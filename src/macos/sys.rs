//! CoreFoundation / CoreGraphics / ApplicationServices 原生最小 FFI 绑定。

#![allow(
    non_upper_case_globals,
    non_camel_case_types,
    dead_code,
    clippy::not_unsafe_ptr_arg_deref
)]

use std::ffi::{c_char, c_double, c_int, c_uint, c_void, CStr, CString};
use std::ptr;

use crate::types::Rect;

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFArrayRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFNumberRef = *const c_void;
pub type CFBooleanRef = *const c_void;
pub type CFIndex = isize;
pub type CFTypeID = usize;
pub type CFStringEncoding = u32;
pub type CFNumberType = isize;

pub type CGWindowID = u32;
pub type CGDirectDisplayID = u32;
pub type CGEventRef = *mut c_void;
pub type CGEventSourceRef = *mut c_void;
pub type CGEventType = u32;
pub type CGMouseButton = u32;
pub type CGEventTapLocation = u32;
pub type CGEventSourceStateID = i32;
pub type CGScrollEventUnit = u32;
pub type CGEventFlags = u64;
pub type CGEventField = u32;
pub type CGKeyCode = u16;
pub type CGWindowListOption = u32;

pub type AXUIElementRef = *const c_void;
pub type AXError = i32;
pub type AXValueRef = *const c_void;
pub type AXValueType = u32;

pub const kCFStringEncodingUTF8: CFStringEncoding = 0x0800_0100;
pub const kCFNumberSInt32Type: CFNumberType = 3;
pub const kCFNumberSInt64Type: CFNumberType = 4;
pub const kCFNumberFloat64Type: CFNumberType = 6;

pub const kCGWindowListOptionAll: CGWindowListOption = 0;
pub const kCGWindowListOptionOnScreenOnly: CGWindowListOption = 1 << 0;
pub const kCGWindowListExcludeDesktopElements: CGWindowListOption = 1 << 4;
pub const kCGNullWindowID: CGWindowID = 0;

pub const kCGEventSourceStateHIDSystemState: CGEventSourceStateID = 1;
pub const kCGEventSourceStateCombinedSessionState: CGEventSourceStateID = 0;
pub const kCGAnyInputEventType: CGEventType = !0u32;

pub const kCGEventLeftMouseDown: CGEventType = 1;
pub const kCGEventLeftMouseUp: CGEventType = 2;
pub const kCGEventRightMouseDown: CGEventType = 3;
pub const kCGEventRightMouseUp: CGEventType = 4;
pub const kCGEventMouseMoved: CGEventType = 5;
pub const kCGEventLeftMouseDragged: CGEventType = 6;
pub const kCGEventRightMouseDragged: CGEventType = 7;
pub const kCGEventOtherMouseDown: CGEventType = 25;
pub const kCGEventOtherMouseUp: CGEventType = 26;
pub const kCGEventOtherMouseDragged: CGEventType = 27;

pub const kCGMouseButtonLeft: CGMouseButton = 0;
pub const kCGMouseButtonRight: CGMouseButton = 1;
pub const kCGMouseButtonCenter: CGMouseButton = 2;

pub const kCGHIDEventTap: CGEventTapLocation = 0;
pub const kCGScrollEventUnitPixel: CGScrollEventUnit = 0;
pub const kCGMouseEventClickState: CGEventField = 1;

pub const kCGEventFlagMaskShift: CGEventFlags = 1 << 17;
pub const kCGEventFlagMaskControl: CGEventFlags = 1 << 18;
pub const kCGEventFlagMaskAlternate: CGEventFlags = 1 << 19;
pub const kCGEventFlagMaskCommand: CGEventFlags = 1 << 20;

pub const kAXErrorSuccess: AXError = 0;
pub const kAXValueTypeCGPoint: AXValueType = 1;
pub const kAXValueTypeCGSize: AXValueType = 2;
pub const kAXValueTypeCGRect: AXValueType = 3;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CGPoint {
    pub x: c_double,
    pub y: c_double,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CGSize {
    pub width: c_double,
    pub height: c_double,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

impl From<CGRect> for Rect {
    fn from(r: CGRect) -> Self {
        Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
    }
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    pub static kCFBooleanTrue: CFBooleanRef;

    pub fn CFStringGetTypeID() -> CFTypeID;
    pub fn CFStringCreateWithCString(
        alloc: CFTypeRef,
        c_str: *const c_char,
        encoding: CFStringEncoding,
    ) -> CFStringRef;
    pub fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
    pub fn CFStringGetMaximumSizeForEncoding(
        length: CFIndex,
        encoding: CFStringEncoding,
    ) -> CFIndex;
    pub fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: CFStringEncoding,
    ) -> bool;

    pub fn CFNumberGetTypeID() -> CFTypeID;
    pub fn CFNumberGetValue(
        number: CFNumberRef,
        the_type: CFNumberType,
        value_ptr: *mut c_void,
    ) -> bool;

    pub fn CFBooleanGetTypeID() -> CFTypeID;
    pub fn CFBooleanGetValue(boolean: CFBooleanRef) -> bool;

    pub fn CFArrayGetTypeID() -> CFTypeID;
    pub fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
    pub fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> CFTypeRef;

    pub fn CFDictionaryGetTypeID() -> CFTypeID;
    pub fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub fn CGPreflightScreenCaptureAccess() -> bool;
    pub fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
    pub fn CGEventSourceSecondsSinceLastEventType(
        state_id: CGEventSourceStateID,
        event_type: CGEventType,
    ) -> c_double;
    pub fn CGEventSourceKeyState(state_id: CGEventSourceStateID, key: CGKeyCode) -> bool;
    pub fn CGWindowListCopyWindowInfo(
        option: CGWindowListOption,
        relative_to_window: CGWindowID,
    ) -> CFArrayRef;
    pub fn CGRectMakeWithDictionaryRepresentation(
        dict: CFDictionaryRef,
        rect: *mut CGRect,
    ) -> bool;
    pub fn CGMainDisplayID() -> CGDirectDisplayID;
    pub fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;

    pub fn CGEventSourceCreate(state_id: CGEventSourceStateID) -> CGEventSourceRef;
    pub fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    pub fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    pub fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: CGEventType,
        mouse_cursor_position: CGPoint,
        mouse_button: CGMouseButton,
    ) -> CGEventRef;
    pub fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: CGKeyCode,
        key_down: bool,
    ) -> CGEventRef;
    pub fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        string_length: usize,
        unicode_string: *const u16,
    );
    pub fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: CGScrollEventUnit,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    pub fn CGEventSetFlags(event: CGEventRef, flags: CGEventFlags);
    pub fn CGEventSetIntegerValueField(event: CGEventRef, field: CGEventField, value: i64);
    pub fn CGEventPost(tap: CGEventTapLocation, event: CGEventRef);
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub fn AXIsProcessTrusted() -> bool;
    pub fn AXUIElementCreateApplication(pid: c_int) -> AXUIElementRef;
    pub fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    pub fn AXValueGetTypeID() -> CFTypeID;
    pub fn AXValueGetValue(
        value: AXValueRef,
        the_type: AXValueType,
        value_ptr: *mut c_void,
    ) -> bool;
}

/// CF 对象 RAII 守卫，自动调用 `CFRelease`。
pub struct CfRef(pub CFTypeRef);

impl CfRef {
    pub fn new(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    /// 增加一次 CoreFoundation 引用计数并交由 RAII 守卫管理（用于 BFS 队列安全跨父节点生命周期持有）。
    pub fn retain(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            unsafe { CFRetain(ptr) };
            Some(Self(ptr))
        }
    }

    pub fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

/// 将 Rust `&str` 转换为临时 `CFString`。
pub fn cf_string(s: &str) -> Option<CfRef> {
    let c = CString::new(s).ok()?;
    let ptr = unsafe { CFStringCreateWithCString(ptr::null(), c.as_ptr(), kCFStringEncodingUTF8) };
    CfRef::new(ptr)
}

/// 读取 `CFStringRef` 到 Rust `String`（若类型不匹配返回 None）。
pub fn cf_string_to_rust(ptr: CFTypeRef) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != CFStringGetTypeID() {
            return None;
        }
        let len = CFStringGetLength(ptr);
        if len <= 0 {
            return Some(String::new());
        }
        let max_size = CFStringGetMaximumSizeForEncoding(len, kCFStringEncodingUTF8) + 1;
        if max_size <= 0 {
            return None;
        }
        let mut buf = vec![0u8; max_size as usize];
        if CFStringGetCString(
            ptr,
            buf.as_mut_ptr() as *mut c_char,
            max_size,
            kCFStringEncodingUTF8,
        ) {
            let cstr = CStr::from_ptr(buf.as_ptr() as *const c_char);
            Some(cstr.to_string_lossy().into_owned())
        } else {
            None
        }
    }
}

/// 从 `CFDictionaryRef` 取键对应裸指针（借用语义，不增加引用计数）。
pub fn cf_dict_get(dict: CFDictionaryRef, key: &str) -> Option<CFTypeRef> {
    if dict.is_null() {
        return None;
    }
    let cf_key = cf_string(key)?;
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_ptr()) };
    if val.is_null() {
        None
    } else {
        Some(val)
    }
}

pub fn cf_dict_get_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    cf_string_to_rust(cf_dict_get(dict, key)?)
}

pub fn cf_dict_get_bool(dict: CFDictionaryRef, key: &str) -> Option<bool> {
    let val = cf_dict_get(dict, key)?;
    unsafe {
        let tid = CFGetTypeID(val);
        if tid == CFBooleanGetTypeID() {
            Some(CFBooleanGetValue(val))
        } else if tid == CFNumberGetTypeID() {
            let mut n: i64 = 0;
            if CFNumberGetValue(val, kCFNumberSInt64Type, &mut n as *mut i64 as *mut c_void) {
                Some(n != 0)
            } else {
                None
            }
        } else {
            None
        }
    }
}

pub fn cf_dict_get_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    let val = cf_dict_get(dict, key)?;
    unsafe {
        if CFGetTypeID(val) != CFNumberGetTypeID() {
            return None;
        }
        let mut n: i64 = 0;
        if CFNumberGetValue(val, kCFNumberSInt64Type, &mut n as *mut i64 as *mut c_void) {
            Some(n)
        } else {
            None
        }
    }
}

pub fn cf_dict_get_rect(dict: CFDictionaryRef, key: &str) -> Option<Rect> {
    let val = cf_dict_get(dict, key)?;
    unsafe {
        if CFGetTypeID(val) != CFDictionaryGetTypeID() {
            return None;
        }
        let mut r = CGRect::default();
        if CGRectMakeWithDictionaryRepresentation(val, &mut r) {
            Some(r.into())
        } else {
            None
        }
    }
}

/// 读取主显示器逻辑分辨率矩形。
pub fn main_display_bounds() -> Rect {
    let r = unsafe { CGDisplayBounds(CGMainDisplayID()) };
    if r.size.width > 0.0 && r.size.height > 0.0 {
        r.into()
    } else {
        Rect::new(0.0, 0.0, 1440.0, 900.0)
    }
}

/// 获取当前真实鼠标坐标（逻辑像素）。
pub fn current_mouse_location() -> Option<(f64, f64)> {
    let ev = CfRef::new(unsafe { CGEventCreate(ptr::null_mut()) } as CFTypeRef)?;
    let pt = unsafe { CGEventGetLocation(ev.as_ptr() as CGEventRef) };
    Some((pt.x, pt.y))
}

/// 保留 unused warning 抑制说明：kCGEventSourceStateCombinedSessionState 备用。
pub fn is_key_pressed(key_code: CGKeyCode) -> bool {
    unsafe { CGEventSourceKeyState(kCGEventSourceStateHIDSystemState, key_code) }
}

/// 辅助：读取 CGWindowListCopyWindowInfo 中整数 c_uint / c_int 快捷函数。
pub fn _check_types(_u: c_uint, _i: c_int) {}
