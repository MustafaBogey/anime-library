//! The GPU render path (Windows): mpv's OpenGL renderer draws each frame into a D3D11 texture
//! that Rune reads on its own device, so scaling, colour conversion and subtitles run on the GPU
//! at the element's full size.
//!
//! libmpv's render API offers only `opengl` and `sw`, and Rune takes BGRA8 D3D shared textures
//! (`NativeSurface::push_shared`). The bridge is `WGL_NV_DX_interop2`:
//! - a hidden WGL context on this thread, current for the thread's life;
//! - a D3D11 device on the adapter that context runs on (by `GL_DEVICE_LUID_EXT`), which must be
//!   the adapter Rune draws with (`adapter_luid`; checked before every frame);
//! - a small ring of BGRA8 textures made with `MISC_SHARED | MISC_SHARED_NTHANDLE`, each shared
//!   by a unique name, registered with GL and bound to an FBO mpv renders into;
//! - a shared release fence Rune signals to a frame's id once it has copied that frame.
//!
//! One frame: take a slot no one reads → lock it for GL → mpv renders into its FBO → unlock →
//! a D3D11 fence on the same queue marks the GL work done and this thread waits for it (Rune
//! wants a pushed texture complete) → push. A slot is written again only once Rune's copy of it
//! is done, or once it's certain Rune never took it (replaced unread).

#![allow(unsafe_code)]

use rune::NativeSurface;
use rune::native_surface::Frame;
use rune::native_surface::windows::SharedTexture;
use std::ffi::{CStr, c_char, c_void};
use std::sync::Weak;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, HMODULE, HWND, LPARAM, LRESULT, LUID, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4, IDXGIResource1};
use windows::Win32::Graphics::Gdi::{GetDC, HDC, ReleaseDC};
use windows::Win32::Graphics::OpenGL::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_OWNDC, CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, Interface, PCSTR, PCWSTR, w};

/// Textures in the ring: the one Rune shows, one it may still be copying, the one mpv draws and
/// a spare. Made as needed, so a paused file makes one.
const RING: usize = 4;
/// How long a slot may wait for Rune's copy before it is written anyway.
const RELEASE_WAIT: Duration = Duration::from_millis(100);
/// How long the GL work of one frame may take on the GPU.
const READY_WAIT: Duration = Duration::from_millis(1000);

pub const GL_RGBA8: i32 = 0x8058;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_NUM_EXTENSIONS: u32 = 0x821D;
const GL_DEVICE_LUID_EXT: u32 = 0x9599;
const WGL_ACCESS_WRITE_DISCARD_NV: u32 = 0x0002;

/// Names stay unique for the process: Rune keeps opened textures by name, so a name reused for a
/// texture of another size would open the old one.
static SERIAL: AtomicU64 = AtomicU64::new(0);

/// The adapter Rune draws with, once it has made a window's device.
pub fn rune_adapter() -> Option<(i32, u32)> {
    rune::native_surface::windows::adapter_luid()
}

fn unique(what: &str) -> String {
    format!("AnimeRune-mpv-{}-{what}-{}", std::process::id(), SERIAL.fetch_add(1, Ordering::Relaxed))
}

type DxOpenDevice = unsafe extern "system" fn(*mut c_void) -> HANDLE;
type DxCloseDevice = unsafe extern "system" fn(HANDLE) -> i32;
type DxRegister = unsafe extern "system" fn(HANDLE, *mut c_void, u32, u32, u32) -> HANDLE;
type DxUnregister = unsafe extern "system" fn(HANDLE, HANDLE) -> i32;
type DxLock = unsafe extern "system" fn(HANDLE, i32, *mut HANDLE) -> i32;
type GenFramebuffers = unsafe extern "system" fn(i32, *mut u32);
type DeleteFramebuffers = unsafe extern "system" fn(i32, *const u32);
type BindFramebuffer = unsafe extern "system" fn(u32, u32);
type FramebufferTexture2D = unsafe extern "system" fn(u32, u32, u32, u32, i32);
type CheckFramebufferStatus = unsafe extern "system" fn(u32) -> u32;
type GetStringi = unsafe extern "system" fn(u32, u32) -> *const u8;
type GetUnsignedBytev = unsafe extern "system" fn(u32, *mut u8);
type GetExtensionsString = unsafe extern "system" fn(HDC) -> *const c_char;

/// The GL entry points this module calls itself (mpv resolves its own through
/// [`get_proc_address`]).
struct Gl {
    dx_open: DxOpenDevice,
    dx_close: DxCloseDevice,
    dx_register: DxRegister,
    dx_unregister: DxUnregister,
    dx_lock: DxLock,
    dx_unlock: DxLock,
    gen_fbos: GenFramebuffers,
    delete_fbos: DeleteFramebuffers,
    bind_fbo: BindFramebuffer,
    fbo_texture: FramebufferTexture2D,
    fbo_status: CheckFramebufferStatus,
}

/// A GL or WGL function of the current context: `wglGetProcAddress`, then opengl32's exports
/// (GL 1.1 entry points are only there). For mpv too, through [`get_proc_address`].
///
/// # Safety
/// A GL context is current on this thread.
unsafe fn proc(name: &CStr) -> *mut c_void {
    // SAFETY: plain lookups; wglGetProcAddress returns 0..=3 or -1 for "not found" on some drivers.
    unsafe {
        match wglGetProcAddress(PCSTR(name.as_ptr().cast())) {
            Some(f) if !matches!(f as usize, 1 | 2 | 3 | usize::MAX) => f as *mut c_void,
            _ => {
                let gl = GetModuleHandleW(w!("opengl32.dll")).unwrap_or_default();
                GetProcAddress(gl, PCSTR(name.as_ptr().cast())).map_or(std::ptr::null_mut(), |f| f as *mut c_void)
            }
        }
    }
}

/// mpv's `get_proc_address` callback. Runs on the render thread, inside mpv's render calls.
pub unsafe extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: mpv passes a NUL-terminated name and calls this with the context current.
    unsafe { proc(CStr::from_ptr(name)) }
}

/// Looks up a function the module can't work without.
///
/// # Safety
/// A GL context is current, and `T` is the function's pointer type.
unsafe fn need<T: Copy>(name: &CStr) -> Result<T, String> {
    // SAFETY: as above; a non-null pointer of the documented signature, transmuted to it.
    let p = unsafe { proc(name) };
    if p.is_null() {
        return Err(format!("the GL driver has no {}", name.to_string_lossy()));
    }
    debug_assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
    Ok(unsafe { std::mem::transmute_copy(&p) })
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the default handling, for a message-only window that never shows.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// One texture of the ring.
struct Slot {
    texture: ID3D11Texture2D,
    /// The named NT handle: the name lives while a handle to it is open.
    handle: HANDLE,
    name: String,
    gl_texture: u32,
    fbo: u32,
    /// The texture registered with GL.
    object: HANDLE,
    size: (u32, u32),
    /// The id of the frame last pushed from it (the release fence value that frees it); 0 when
    /// nothing pushed from it can still be read.
    value: u64,
    /// That frame, while Rune's surface or renderer holds it.
    frame: Weak<Frame>,
}

/// The GL context, the D3D11 device on its adapter, the ring and the fences. Made, used and
/// dropped on the render thread, after mpv's render context is freed.
pub struct Gpu {
    /// The window, GL context, interop device and handles. First, so they go before the D3D11
    /// objects below.
    parts: Partial,
    gl: Gl,
    context: ID3D11DeviceContext4,
    device: ID3D11Device,
    luid: (i32, u32),
    /// Signalled by Rune after its copy of a frame, to that frame's id.
    release: ID3D11Fence,
    release_name: String,
    /// Signalled here after each frame's GL work.
    ready: ID3D11Fence,
    ready_value: u64,
    slots: Vec<Slot>,
    /// What the GPU is called, for the log.
    renderer: String,
}

/// A slot taken and locked for one frame; [`Gpu::finish`] unlocks it.
pub struct Target {
    slot: usize,
    pub fbo: i32,
}

impl Gpu {
    /// The GL context (current on this thread from now on), the D3D11 device on the same
    /// adapter, and the interop device between them. `want` is Rune's adapter when known.
    pub fn new(want: Option<(i32, u32)>) -> Result<Gpu, String> {
        // SAFETY: the window, DC and context are made and checked one by one; `Partial` frees
        // whatever exists if a later step fails.
        unsafe {
            let mut p = Partial::default();
            let instance = GetModuleHandleW(None).map_err(|e| format!("module: {e}"))?;
            let class = w!("AnimeRuneMpvGl");
            let wc = WNDCLASSW { style: CS_OWNDC, lpfnWndProc: Some(window_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
            // A second player registers the class again; that fails harmlessly.
            RegisterClassW(&wc);
            // Message-only: no broadcasts reach it, so this thread never has to pump messages.
            p.window = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("anime-mpv"), WS_OVERLAPPED, 0, 0, 16, 16, Some(HWND_MESSAGE), None, Some(instance.into()), None)
                .map_err(|e| format!("GL window: {e}"))?;
            p.dc = GetDC(Some(p.window));
            if p.dc.is_invalid() {
                return Err("GL window has no DC".into());
            }
            let pfd = PIXELFORMATDESCRIPTOR {
                nSize: size_of::<PIXELFORMATDESCRIPTOR>() as u16,
                nVersion: 1,
                dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
                iPixelType: PFD_TYPE_RGBA,
                cColorBits: 32,
                iLayerType: PFD_MAIN_PLANE.0 as u8,
                ..Default::default()
            };
            let format = ChoosePixelFormat(p.dc, &pfd);
            if format == 0 {
                return Err("no GL pixel format".into());
            }
            SetPixelFormat(p.dc, format, &pfd).map_err(|e| format!("GL pixel format: {e}"))?;
            p.glrc = wglCreateContext(p.dc).map_err(|e| format!("GL context: {e}"))?;
            wglMakeCurrent(p.dc, p.glrc).map_err(|e| format!("GL context current: {e}"))?;
            let string = |name| {
                let s = glGetString(name);
                if s.is_null() { String::new() } else { CStr::from_ptr(s.cast()).to_string_lossy().into_owned() }
            };
            let renderer = string(GL_RENDERER);
            let version = string(GL_VERSION);

            let wgl_extensions: GetExtensionsString = need(c"wglGetExtensionsStringARB")?;
            let ext = wgl_extensions(p.dc);
            if ext.is_null() {
                return Err(format!("{renderer} lists no WGL extensions"));
            }
            let wgl = CStr::from_ptr(ext).to_string_lossy().into_owned();
            if !wgl.split(' ').any(|e| e == "WGL_NV_DX_interop2") {
                return Err(format!("{renderer} has no WGL_NV_DX_interop2"));
            }
            let gl = Gl {
                dx_open: need(c"wglDXOpenDeviceNV")?,
                dx_close: need(c"wglDXCloseDeviceNV")?,
                dx_register: need(c"wglDXRegisterObjectNV")?,
                dx_unregister: need(c"wglDXUnregisterObjectNV")?,
                dx_lock: need(c"wglDXLockObjectsNV")?,
                dx_unlock: need(c"wglDXUnlockObjectsNV")?,
                gen_fbos: need(c"glGenFramebuffers")?,
                delete_fbos: need(c"glDeleteFramebuffers")?,
                bind_fbo: need(c"glBindFramebuffer")?,
                fbo_texture: need(c"glFramebufferTexture2D")?,
                fbo_status: need(c"glCheckFramebufferStatus")?,
            };

            // The adapter GL runs on: exactly by LUID where the driver tells, else by name.
            let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(|e| format!("DXGI: {e}"))?;
            let luid = match gl_luid() {
                Some(l) => l,
                None => adapter_named(&factory, &renderer, want).ok_or_else(|| format!("no DXGI adapter matches GL's {renderer:?}"))?,
            };
            if let Some(w) = want
                && w != luid
            {
                return Err(format!("GL runs on {renderer} ({luid:x?}), Rune on another GPU ({w:x?})"));
            }
            let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(LUID { LowPart: luid.1, HighPart: luid.0 }).map_err(|e| format!("GL's adapter: {e}"))?;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11 device: {e}"))?;
            let device = device.ok_or("D3D11 device")?;
            let device5 = device.cast::<ID3D11Device5>().map_err(|_| "D3D11 fences need Windows 10 1703")?;
            let context = context.ok_or("D3D11 context")?.cast::<ID3D11DeviceContext4>().map_err(|_| "D3D11 fences need Windows 10 1703")?;

            p.interop = (gl.dx_open)(device.as_raw());
            if p.interop.is_invalid() || p.interop.0.is_null() {
                return Err(format!("wglDXOpenDeviceNV failed on {renderer}"));
            }
            p.close = Some(gl.dx_close);
            let fence = |flags, what: &str| {
                let mut f: Option<ID3D11Fence> = None;
                device5.CreateFence(0, flags, &mut f).map_err(|e| format!("{what} fence: {e}"))?;
                f.ok_or_else(|| format!("{what} fence"))
            };
            let release = fence(D3D11_FENCE_FLAG_SHARED, "release")?;
            let release_name = unique("read");
            p.release_handle = release.CreateSharedHandle(None, GENERIC_ALL.0, &HSTRING::from(&release_name)).map_err(|e| format!("share release fence: {e}"))?;
            let ready = fence(D3D11_FENCE_FLAG_NONE, "ready")?;
            p.release_event = CreateEventW(None, false, false, PCWSTR::null()).map_err(|e| format!("event: {e}"))?;
            p.ready_event = CreateEventW(None, false, false, PCWSTR::null()).map_err(|e| format!("event: {e}"))?;
            Ok(Gpu {
                parts: p,
                gl,
                context,
                device,
                luid,
                release,
                release_name,
                ready,
                ready_value: 0,
                slots: Vec::with_capacity(RING),
                renderer: format!("{renderer} ({version})"),
            })
        }
    }

    /// The adapter this renders on (`HighPart`, `LowPart`), as Rune's `adapter_luid` reports one.
    pub fn luid(&self) -> (i32, u32) {
        self.luid
    }

    /// The GPU and GL version, for the log.
    pub fn renderer(&self) -> &str {
        &self.renderer
    }

    /// Takes a slot for a `w`×`h` frame and locks it for GL. `drawn` is the id of the last frame
    /// Rune drew from the surface (`NativeSurface::timing`).
    pub fn begin(&mut self, w: u32, h: u32, drawn: Option<u64>) -> Result<Target, String> {
        let slot = self.take(w, h, drawn)?;
        let s = &mut self.slots[slot];
        // SAFETY: the object is registered on this interop device; GL is current.
        if unsafe { (self.gl.dx_lock)(self.parts.interop, 1, &mut s.object) } == 0 {
            return Err(format!("wglDXLockObjectsNV: {}", std::io::Error::last_os_error()));
        }
        Ok(Target { slot, fbo: s.fbo as i32 })
    }

    /// After mpv rendered into `t`: unlocks it and waits until the GPU has done the GL work, so
    /// the texture is complete before Rune is told about it.
    pub fn finish(&mut self, t: &Target) -> Result<(), String> {
        let s = &mut self.slots[t.slot];
        // SAFETY: locked in `begin` on this thread. Unlocking orders the GL work before any later
        // D3D11 use of the texture, so the fence below follows it.
        if unsafe { (self.gl.dx_unlock)(self.parts.interop, 1, &mut s.object) } == 0 {
            return Err(format!("wglDXUnlockObjectsNV: {}", std::io::Error::last_os_error()));
        }
        self.ready_value += 1;
        let v = self.ready_value;
        // SAFETY: a signal on the immediate context after the GL work, sent by the flush.
        unsafe {
            self.context.Signal(&self.ready, v).map_err(|e| format!("ready fence: {e}"))?;
            self.context.Flush();
        }
        if !wait(&self.ready, self.parts.ready_event, v, READY_WAIT) {
            return Err(format!("the GPU took over {READY_WAIT:?} to render a frame"));
        }
        Ok(())
    }

    /// Pushes the frame in `t` to `surface` as frame `id`: Rune opens its texture by name and
    /// signals the release fence to `id` once it has copied it. The slot waits for that (or for
    /// proof Rune skipped the frame) before mpv writes it again.
    pub fn push(&mut self, t: &Target, id: u64, surface: &NativeSurface) -> Result<(), String> {
        let s = &mut self.slots[t.slot];
        let frame = SharedTexture::named(s.name.clone(), s.size.0, s.size.1).release_fence(self.release_name.clone(), id);
        surface.push_shared(frame, id)?;
        s.value = id;
        s.frame = surface.latest().filter(|f| f.id == id).as_ref().map(std::sync::Arc::downgrade).unwrap_or_default();
        Ok(())
    }

    /// A slot whose last frame Rune is done with, made or remade at `w`×`h` as needed.
    fn take(&mut self, w: u32, h: u32, drawn: Option<u64>) -> Result<usize, String> {
        let deadline = Instant::now() + RELEASE_WAIT;
        loop {
            // SAFETY: a plain read of the fence's value.
            let released = unsafe { self.release.GetCompletedValue() };
            let free = |s: &Slot| {
                s.value == 0
                    || released >= s.value
                    // Replaced before Rune drew it: no one holds the frame and Rune drew only
                    // older ones, so it was never read and its fence value never comes.
                    || (s.frame.strong_count() == 0 && drawn.is_none_or(|d| d < s.value))
            };
            if let Some(i) = self.slots.iter().position(|s| free(s) && s.size == (w, h)) {
                self.slots[i].value = 0;
                return Ok(i);
            }
            if self.slots.len() < RING {
                let s = self.slot(w, h)?;
                self.slots.push(s);
                return Ok(self.slots.len() - 1);
            }
            if let Some(i) = self.slots.iter().position(free) {
                let s = self.slot(w, h)?;
                let old = std::mem::replace(&mut self.slots[i], s);
                self.drop_slot(old);
                return Ok(i);
            }
            let oldest = self.slots.iter().enumerate().min_by_key(|(_, s)| s.value).map(|(i, s)| (i, s.value)).unwrap();
            let left = deadline.saturating_duration_since(Instant::now());
            if wait(&self.release, self.parts.release_event, oldest.1, left) {
                continue;
            }
            // Rune holds every frame and hasn't read the oldest within the wait (a window that
            // stopped drawing). Writing it may tear that one stale frame, never more.
            debug!("gpu: frame {} not released after {RELEASE_WAIT:?}; reusing its texture", oldest.1);
            let i = oldest.0;
            if self.slots[i].size != (w, h) {
                let s = self.slot(w, h)?;
                let old = std::mem::replace(&mut self.slots[i], s);
                self.drop_slot(old);
            }
            self.slots[i].value = 0;
            return Ok(i);
        }
    }

    /// A shared BGRA8 texture, registered with GL and bound to its own FBO.
    fn slot(&mut self, w: u32, h: u32) -> Result<Slot, String> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
        };
        let name = unique("frame");
        // SAFETY: a texture of `desc`, shared under `name`, registered with the interop device and
        // attached to a new FBO while locked; each step's failure releases the earlier ones.
        unsafe {
            let mut texture = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(|e| format!("frame texture {w}x{h}: {e}"))?;
            let texture = texture.ok_or("frame texture")?;
            let handle = texture
                .cast::<IDXGIResource1>()
                .and_then(|r| r.CreateSharedHandle(None, GENERIC_ALL.0, &HSTRING::from(&name)))
                .map_err(|e| format!("share frame texture: {e}"))?;
            let mut gl_texture = 0;
            glGenTextures(1, &mut gl_texture);
            let mut object = (self.gl.dx_register)(self.parts.interop, texture.as_raw(), gl_texture, GL_TEXTURE_2D, WGL_ACCESS_WRITE_DISCARD_NV);
            if object.0.is_null() {
                let e = std::io::Error::last_os_error();
                glDeleteTextures(1, &gl_texture);
                CloseHandle(handle).ok();
                return Err(format!("wglDXRegisterObjectNV {w}x{h}: {e}"));
            }
            let mut fbo = 0;
            (self.gl.gen_fbos)(1, &mut fbo);
            let mut status = 0;
            if (self.gl.dx_lock)(self.parts.interop, 1, &mut object) != 0 {
                (self.gl.bind_fbo)(GL_FRAMEBUFFER, fbo);
                (self.gl.fbo_texture)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, gl_texture, 0);
                status = (self.gl.fbo_status)(GL_FRAMEBUFFER);
                (self.gl.bind_fbo)(GL_FRAMEBUFFER, 0);
                (self.gl.dx_unlock)(self.parts.interop, 1, &mut object);
            }
            let slot = Slot { texture, handle, name, gl_texture, fbo, object, size: (w, h), value: 0, frame: Weak::new() };
            if status != GL_FRAMEBUFFER_COMPLETE {
                self.drop_slot(slot);
                return Err(format!("frame FBO {w}x{h} incomplete ({status:#x})"));
            }
            Ok(slot)
        }
    }

    fn drop_slot(&mut self, s: Slot) {
        // SAFETY: the slot's GL objects belong to this context, current on this thread; it isn't
        // locked (locks never outlive a frame). Rune holds its own reference to anything it opened.
        unsafe {
            (self.gl.dx_unregister)(self.parts.interop, s.object);
            (self.gl.delete_fbos)(1, &s.fbo);
            glDeleteTextures(1, &s.gl_texture);
            CloseHandle(s.handle).ok();
        }
        drop(s.texture);
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // The slots' GL objects first, while the context and interop device live (`parts`
        // frees those next).
        for s in std::mem::take(&mut self.slots) {
            self.drop_slot(s);
        }
    }
}

/// Waits until `fence` reaches `value`, at most `limit`. True once it has.
fn wait(fence: &ID3D11Fence, event: HANDLE, value: u64, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        // SAFETY: plain fence calls with a live auto-reset event. An event armed by an earlier
        // wait that gave up may fire early, hence the value check around each wait.
        unsafe {
            if fence.GetCompletedValue() >= value {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || fence.SetEventOnCompletion(value, event).is_err() {
                return false;
            }
            if WaitForSingleObject(event, left.as_millis().max(1) as u32) != WAIT_OBJECT_0 {
                return fence.GetCompletedValue() >= value;
            }
        }
    }
}

/// The current GL context's adapter, by `GL_EXT_memory_object_win32`'s `GL_DEVICE_LUID_EXT`.
///
/// # Safety
/// A GL context is current.
unsafe fn gl_luid() -> Option<(i32, u32)> {
    // SAFETY: GL 3.0 queries on the current context; the LUID query only once the extension
    // is listed.
    unsafe {
        let stringi: GetStringi = need(c"glGetStringi").ok()?;
        let mut n = 0;
        glGetIntegerv(GL_NUM_EXTENSIONS, &mut n);
        let listed = (0..n.max(0) as u32).any(|i| {
            let e = stringi(GL_EXTENSIONS, i);
            !e.is_null() && CStr::from_ptr(e.cast()).to_bytes() == b"GL_EXT_memory_object_win32"
        });
        if !listed {
            return None;
        }
        let get: GetUnsignedBytev = need(c"glGetUnsignedBytevEXT").ok()?;
        let mut luid = [0u8; 8];
        get(GL_DEVICE_LUID_EXT, luid.as_mut_ptr());
        let low = u32::from_le_bytes(luid[0..4].try_into().unwrap());
        let high = i32::from_le_bytes(luid[4..8].try_into().unwrap());
        (low != 0 || high != 0).then_some((high, low))
    }
}

/// Without a LUID from GL: the hardware adapter named like GL's renderer, Rune's if it is one.
fn adapter_named(factory: &IDXGIFactory4, renderer: &str, want: Option<(i32, u32)>) -> Option<(i32, u32)> {
    let mut found = Vec::new();
    // SAFETY: plain enumeration and descriptor reads.
    unsafe {
        let mut i = 0;
        while let Ok(a) = factory.EnumAdapters1(i) {
            i += 1;
            let Ok(d) = a.GetDesc1() else { continue };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let name = String::from_utf16_lossy(&d.Description);
            let name = name.trim_end_matches('\0').trim();
            if !name.is_empty() && (renderer.contains(name) || name.contains(renderer)) {
                found.push((d.AdapterLuid.HighPart, d.AdapterLuid.LowPart));
            }
        }
    }
    want.filter(|w| found.contains(w)).or_else(|| found.first().copied())
}

/// What `Gpu::new` made so far, freed in reverse if it stops halfway (and by `Gpu`'s drop).
#[derive(Default)]
struct Partial {
    window: HWND,
    dc: HDC,
    glrc: HGLRC,
    interop: HANDLE,
    close: Option<DxCloseDevice>,
    release_handle: HANDLE,
    release_event: HANDLE,
    ready_event: HANDLE,
}

impl Partial {
    fn free(&mut self) {
        // SAFETY: each handle is ours, freed once (zeroed after), in reverse order of making;
        // the interop device closes while its GL context is still current.
        unsafe {
            let valid = |h: HANDLE| !h.is_invalid() && !h.0.is_null();
            if valid(self.interop)
                && let Some(close) = self.close
            {
                close(self.interop);
            }
            for h in [self.release_handle, self.release_event, self.ready_event] {
                if valid(h) {
                    CloseHandle(h).ok();
                }
            }
            if !self.glrc.is_invalid() {
                let _ = wglMakeCurrent(HDC::default(), HGLRC::default());
                let _ = wglDeleteContext(self.glrc);
            }
            if !self.dc.is_invalid() {
                ReleaseDC(Some(self.window), self.dc);
            }
            if !self.window.is_invalid() {
                let _ = DestroyWindow(self.window);
            }
        }
        // Field by field: assigning a whole `Partial` would drop the old one, and so free again.
        self.interop = HANDLE::default();
        self.close = None;
        self.release_handle = HANDLE::default();
        self.release_event = HANDLE::default();
        self.ready_event = HANDLE::default();
        self.glrc = HGLRC::default();
        self.dc = HDC::default();
        self.window = HWND::default();
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        self.free();
    }
}
