//! Dynamic libmpv binding: the client API subset this crate uses, the render API (software and
//! OpenGL modes), and an `mpv_node` reader. Layouts follow libmpv's `client.h` / `render.h` (API 2.x).

use libloading::Library;
use std::ffi::{CStr, c_char, c_double, c_int, c_void};
use std::path::Path;

pub const FORMAT_STRING: c_int = 1;
pub const FORMAT_FLAG: c_int = 3;
pub const FORMAT_INT64: c_int = 4;
pub const FORMAT_DOUBLE: c_int = 5;
pub const FORMAT_NODE: c_int = 6;
pub const FORMAT_NODE_ARRAY: c_int = 7;
pub const FORMAT_NODE_MAP: c_int = 8;

pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_LOG_MESSAGE: c_int = 2;
pub const EVENT_SET_PROPERTY_REPLY: c_int = 4;
pub const EVENT_COMMAND_REPLY: c_int = 5;
pub const EVENT_START_FILE: c_int = 6;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;
pub const EVENT_PLAYBACK_RESTART: c_int = 21;
pub const EVENT_PROPERTY_CHANGE: c_int = 22;

pub const END_EOF: c_int = 0;
pub const END_STOP: c_int = 2;
pub const END_QUIT: c_int = 3;
pub const END_ERROR: c_int = 4;

pub const RP_INVALID: c_int = 0;
pub const RP_API_TYPE: c_int = 1;
pub const RP_OPENGL_INIT_PARAMS: c_int = 2;
pub const RP_OPENGL_FBO: c_int = 3;
pub const RP_FLIP_Y: c_int = 4;
pub const RP_SW_SIZE: c_int = 17;
pub const RP_SW_FORMAT: c_int = 18;
pub const RP_SW_STRIDE: c_int = 19;
pub const RP_SW_POINTER: c_int = 20;
pub const RENDER_UPDATE_FRAME: u64 = 1;

#[repr(C)]
pub struct RenderParam {
    pub kind: c_int,
    pub data: *mut c_void,
}

/// `mpv_opengl_init_params` (render_gl.h, API 2.x).
#[repr(C)]
pub struct OpenGlInitParams {
    pub get_proc_address: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    pub get_proc_address_ctx: *mut c_void,
}

/// `mpv_opengl_fbo`: the framebuffer mpv renders one frame into.
#[repr(C)]
pub struct OpenGlFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[repr(C)]
pub struct Event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EventProperty {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EventEndFile {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

/// `mpv_event_start_file` (client API 1.108+; older libmpv sends no data).
#[repr(C)]
pub struct EventStartFile {
    pub playlist_entry_id: i64,
}

/// `mpv_event_command`: an async command's result (`loadfile` returns `playlist_entry_id`).
#[repr(C)]
pub struct EventCommand {
    pub result: Node,
}

#[repr(C)]
pub struct EventLogMessage {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union NodeU {
    pub string: *mut c_char,
    pub flag: c_int,
    pub int64: i64,
    pub double: c_double,
    pub list: *mut NodeList,
    pub ba: *mut c_void,
}

#[repr(C)]
pub struct Node {
    pub u: NodeU,
    pub format: c_int,
}

#[repr(C)]
pub struct NodeList {
    pub num: c_int,
    pub values: *mut Node,
    pub keys: *mut *mut c_char,
}

pub type Handle = *mut c_void;
pub type Ctx = *mut c_void;
pub type UpdateFn = unsafe extern "C" fn(*mut c_void);

pub struct Api {
    pub create: unsafe extern "C" fn() -> Handle,
    pub initialize: unsafe extern "C" fn(Handle) -> c_int,
    pub set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    pub command_async: unsafe extern "C" fn(Handle, u64, *const *const c_char) -> c_int,
    pub observe_property: unsafe extern "C" fn(Handle, u64, *const c_char, c_int) -> c_int,
    pub request_log_messages: unsafe extern "C" fn(Handle, *const c_char) -> c_int,
    pub wait_event: unsafe extern "C" fn(Handle, c_double) -> *mut Event,
    pub wakeup: unsafe extern "C" fn(Handle),
    pub terminate_destroy: unsafe extern "C" fn(Handle),
    pub error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    pub client_api_version: unsafe extern "C" fn() -> std::ffi::c_ulong,
    pub get_property_string: unsafe extern "C" fn(Handle, *const c_char) -> *mut c_char,
    pub free: unsafe extern "C" fn(*mut c_void),
    pub rc_create: unsafe extern "C" fn(*mut Ctx, Handle, *mut RenderParam) -> c_int,
    pub rc_set_update_callback: unsafe extern "C" fn(Ctx, Option<UpdateFn>, *mut c_void),
    pub rc_update: unsafe extern "C" fn(Ctx) -> u64,
    pub rc_render: unsafe extern "C" fn(Ctx, *mut RenderParam) -> c_int,
    pub rc_report_swap: unsafe extern "C" fn(Ctx),
    pub rc_free: unsafe extern "C" fn(Ctx),
    // Last: the function pointers above are only valid while the library stays loaded.
    _lib: Library,
}

impl Api {
    pub fn load(dll: &Path) -> Result<Api, String> {
        // SAFETY: loading libmpv and resolving documented client/render API symbols with their
        // documented signatures. The pointers are copied out and `_lib` keeps them valid.
        unsafe {
            let lib = Library::new(dll).map_err(|e| format!("load {}: {e}", dll.display()))?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).map_err(|e| format!("{}: {e}", $name))?
                };
            }
            Ok(Api {
                create: sym!("mpv_create"),
                initialize: sym!("mpv_initialize"),
                set_option_string: sym!("mpv_set_option_string"),
                command_async: sym!("mpv_command_async"),
                observe_property: sym!("mpv_observe_property"),
                request_log_messages: sym!("mpv_request_log_messages"),
                wait_event: sym!("mpv_wait_event"),
                wakeup: sym!("mpv_wakeup"),
                terminate_destroy: sym!("mpv_terminate_destroy"),
                error_string: sym!("mpv_error_string"),
                client_api_version: sym!("mpv_client_api_version"),
                get_property_string: sym!("mpv_get_property_string"),
                free: sym!("mpv_free"),
                rc_create: sym!("mpv_render_context_create"),
                rc_set_update_callback: sym!("mpv_render_context_set_update_callback"),
                rc_update: sym!("mpv_render_context_update"),
                rc_render: sym!("mpv_render_context_render"),
                rc_report_swap: sym!("mpv_render_context_report_swap"),
                rc_free: sym!("mpv_render_context_free"),
                _lib: lib,
            })
        }
    }

    pub fn err(&self, code: c_int) -> String {
        // SAFETY: mpv_error_string returns a static string for any code.
        unsafe { cstr((self.error_string)(code)).unwrap_or_else(|| format!("error {code}")) }
    }
}

/// Copies a borrowed C string.
///
/// # Safety
/// `p` is null or points to a NUL-terminated string valid for the call.
pub unsafe fn cstr(p: *const c_char) -> Option<String> {
    if p.is_null() { None } else { Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()) }
}

/// An owned copy of an `mpv_node` tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    None,
    Str(String),
    Flag(bool),
    Int(i64),
    Double(f64),
    Array(Vec<Value>),
    Map(Vec<(String, Value)>),
}

impl Value {
    /// # Safety
    /// `node` points to a valid `mpv_node` (for the duration of the call).
    pub unsafe fn from_node(node: *const Node) -> Value {
        if node.is_null() {
            return Value::None;
        }
        // SAFETY: the caller guarantees a valid node; the union member read matches `format`.
        unsafe {
            let n = &*node;
            match n.format {
                FORMAT_STRING => cstr(n.u.string).map(Value::Str).unwrap_or(Value::None),
                FORMAT_FLAG => Value::Flag(n.u.flag != 0),
                FORMAT_INT64 => Value::Int(n.u.int64),
                FORMAT_DOUBLE => Value::Double(n.u.double),
                FORMAT_NODE_ARRAY | FORMAT_NODE_MAP if !n.u.list.is_null() => {
                    let list = &*n.u.list;
                    let len = list.num.max(0) as usize;
                    let values = (0..len).map(|i| Value::from_node(list.values.add(i)));
                    if n.format == FORMAT_NODE_ARRAY {
                        Value::Array(values.collect())
                    } else {
                        let keys = (0..len).map(|i| cstr(*list.keys.add(i)).unwrap_or_default());
                        Value::Map(keys.zip(values).collect())
                    }
                }
                _ => Value::None,
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn str(&self, key: &str) -> Option<String> {
        match self.get(key) {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        }
    }
    pub fn int(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(Value::Int(i)) => Some(*i),
            Some(Value::Double(d)) => Some(*d as i64),
            _ => None,
        }
    }
    pub fn double(&self, key: &str) -> Option<f64> {
        match self.get(key) {
            Some(Value::Double(d)) => Some(*d),
            Some(Value::Int(i)) => Some(*i as f64),
            _ => None,
        }
    }
    pub fn flag(&self, key: &str) -> bool {
        matches!(self.get(key), Some(Value::Flag(true)))
    }
}
