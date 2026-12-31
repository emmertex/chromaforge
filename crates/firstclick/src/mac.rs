//! The Objective-C runtime calls. The replacement keeps the method's own type encoding, so AppKit
//! calls it exactly as it called winit's: `- (BOOL)acceptsFirstMouse:(NSEvent *)event`.
//!
//! A context-click (right button) in a window that isn't key never reaches `acceptsFirstMouse:`
//! and doesn't bring the window forward: AppKit hands the press straight to the view. So
//! `rightMouseDown:`, `rightMouseDragged:` and `rightMouseUp:` are wrapped as well. With background
//! clicks off, a press in a window that isn't key raises it and is not passed on, and the drags
//! and the release that follow it aren't either; everything else goes to winit's own method.
//!
//! A palette (a window above the normal level) takes every click, whatever the choice.

use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use objc2::MainThreadMarker;
use objc2::ffi;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{msg_send, sel};
use objc2_app_kit::NSApplication;

use crate::{Error, Result};

/// Whether a background click is also acted on: the replaced method's answer.
pub(crate) static ACCEPT: AtomicBool = AtomicBool::new(true);
/// Whether the method has been replaced on some class.
pub(crate) static REPLACED: AtomicBool = AtomicBool::new(false);

/// winit's view class. Only it is changed, never the views of AppKit's own windows (open and save
/// panels, menus).
const WINIT_VIEW: &CStr = c"WinitView";

pub(crate) fn set(accept: bool) -> Result<()> {
    // still winit's own answer, which is yes: nothing to replace
    if accept && !REPLACED.load(Ordering::Relaxed) {
        ACCEPT.store(accept, Ordering::Relaxed);
        return Ok(());
    }
    let mtm = MainThreadMarker::new().ok_or(Error::NotMainThread)?;
    ACCEPT.store(accept, Ordering::Relaxed);
    replace_on_windows(mtm)
}

/// Replaces the method on winit's view class, found through the app's windows' content views.
fn replace_on_windows(mtm: MainThreadMarker) -> Result<()> {
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        let Some(view) = window.contentView() else { continue };
        // the object's class may be a runtime subclass of winit's (key-value observing makes one)
        if let Some(class) = named_in(view.class(), WINIT_VIEW) {
            // one window is enough: every window's view is of that class
            replace_on(class)?;
            return wrap_context_clicks(class);
        }
    }
    Err(Error::NoWindow)
}

/// `class` or the nearest of its superclasses called `name`.
pub(crate) fn named_in<'a>(class: &'a AnyClass, name: &CStr) -> Option<&'a AnyClass> {
    std::iter::successors(Some(class), |c| c.superclass()).find(|c| c.name() == name)
}

/// Replaces `acceptsFirstMouse:` on `class`, which must define it itself (not only inherit it),
/// so its superclasses keep theirs. Doing it again changes nothing.
pub(crate) fn replace_on(class: &AnyClass) -> Result<()> {
    let sel = sel!(acceptsFirstMouse:);
    let own = class.instance_methods().iter().find(|m| m.name() == sel).copied();
    let Some(method) = own else {
        return Err(Error::NoMethod(class.name().to_string_lossy().into_owned()));
    };
    let reply: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool = accepts_first_mouse;
    // SAFETY: `Imp` is the runtime's untyped function pointer, cast back to the method's own
    // signature by `objc_msgSend` at each call. `accepts_first_mouse` has that signature: the
    // receiver, the selector, one object argument (the event) and a `BOOL` result, as the type
    // encoding passed below says, which is the replaced method's own.
    let imp = unsafe { std::mem::transmute::<extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool, Imp>(reply) };
    // SAFETY: `class` is a live, registered class (we hold a reference to it) and `method` one of
    // its own methods, so its type encoding is a valid C string owned by the runtime. The class
    // pointer is only written by the runtime, under its own lock; it is never read as `&mut` here.
    unsafe {
        let types = ffi::method_getTypeEncoding(method);
        ffi::class_replaceMethod(std::ptr::from_ref(class).cast_mut(), sel, imp, types);
    }
    REPLACED.store(true, Ordering::Relaxed);
    Ok(())
}

/// The replacement: yes (the click also acts) unless background clicks are turned off; always yes in
/// a palette. It doesn't touch the event.
extern "C-unwind" fn accepts_first_mouse(this: *mut AnyObject, _sel: Sel, _event: *mut AnyObject) -> Bool {
    Bool::new(ACCEPT.load(Ordering::Relaxed) || window_of(this).is_some_and(palette))
}

/// What a right-button event does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Right {
    Down,
    Drag,
    Up,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Action {
    /// To winit's own method.
    Pass,
    /// Bring the window forward and drop the press.
    Raise,
    /// Drop the event: it belongs to a press that only raised the window.
    Swallow,
}

/// Set from a press that only raised its window until its release.
static SWALLOWING: AtomicBool = AtomicBool::new(false);

/// The right-button events winit's view takes, with the original method of each (0: not wrapped).
const DOWN: &CStr = c"rightMouseDown:";
const DRAG: &CStr = c"rightMouseDragged:";
const UP: &CStr = c"rightMouseUp:";
static ORIGINAL_DOWN: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_DRAG: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_UP: AtomicUsize = AtomicUsize::new(0);

/// What to do with a right-button event, given the choice, whether the window is key, and whether
/// an earlier press only raised the window.
pub(crate) fn decide(event: Right, accept: bool, key: bool, swallowing: &AtomicBool) -> Action {
    match event {
        Right::Down if !accept && !key => {
            swallowing.store(true, Ordering::Relaxed);
            Action::Raise
        }
        Right::Down => {
            swallowing.store(false, Ordering::Relaxed);
            Action::Pass
        }
        Right::Drag if swallowing.load(Ordering::Relaxed) => Action::Swallow,
        Right::Up if swallowing.swap(false, Ordering::Relaxed) => Action::Swallow,
        Right::Drag | Right::Up => Action::Pass,
    }
}

type Handler = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);

/// Wraps the right-button methods on `class`, which must define each itself. The originals are kept
/// per selector for the whole process, so this is for winit's one view class. A class that lacks a
/// later method is left with the earlier ones wrapped; trying again changes nothing. Doing it again
/// changes nothing (a method already ours is left, so the original is never replaced by the wrap).
pub(crate) fn wrap_context_clicks(class: &AnyClass) -> Result<()> {
    wrap(class, DOWN, sel!(rightMouseDown:), right_down, &ORIGINAL_DOWN)?;
    wrap(class, DRAG, sel!(rightMouseDragged:), right_drag, &ORIGINAL_DRAG)?;
    wrap(class, UP, sel!(rightMouseUp:), right_up, &ORIGINAL_UP)
}

fn wrap(class: &AnyClass, name: &CStr, sel: Sel, handler: Handler, original: &AtomicUsize) -> Result<()> {
    let own = class.instance_methods().iter().find(|m| m.name() == sel).copied();
    let Some(method) = own else {
        return Err(Error::NoMethod(format!("{}: {}", class.name().to_string_lossy(), name.to_string_lossy())));
    };
    // SAFETY: `method` is one of the live class's own methods; the runtime returns its implementation.
    let current = unsafe { ffi::method_getImplementation(method) };
    // a method with no implementation has nothing to hand events on to: leave it
    let Some(current) = current.map(|f| f as usize) else {
        return Err(Error::NoMethod(format!("{}: {} has no implementation", class.name().to_string_lossy(), name.to_string_lossy())));
    };
    if current == handler as usize {
        return Ok(());
    }
    // SAFETY: `Imp` is the runtime's untyped function pointer, cast back to the method's own
    // signature when called. `handler` has it: the receiver, the selector and the event, no result,
    // as the type encoding of `rightMouseDown:` and its siblings says (`v@:@`), which is passed below.
    let imp = unsafe { std::mem::transmute::<Handler, Imp>(handler) };
    // The method's own implementation, read above, is kept for the handler to call; it has the
    // signature `Handler` has.
    original.store(current, Ordering::Relaxed);
    // SAFETY: as in `replace_on`: a live registered class and one of its own methods, so the type
    // encoding is a valid C string owned by the runtime.
    unsafe {
        let types = ffi::method_getTypeEncoding(method);
        ffi::class_replaceMethod(std::ptr::from_ref(class).cast_mut(), sel, imp, types);
    }
    Ok(())
}

extern "C-unwind" fn right_down(this: *mut AnyObject, sel: Sel, event: *mut AnyObject) {
    right(Right::Down, &ORIGINAL_DOWN, this, sel, event);
}

extern "C-unwind" fn right_drag(this: *mut AnyObject, sel: Sel, event: *mut AnyObject) {
    right(Right::Drag, &ORIGINAL_DRAG, this, sel, event);
}

extern "C-unwind" fn right_up(this: *mut AnyObject, sel: Sel, event: *mut AnyObject) {
    right(Right::Up, &ORIGINAL_UP, this, sel, event);
}

fn right(kind: Right, original: &AtomicUsize, this: *mut AnyObject, sel: Sel, event: *mut AnyObject) {
    let window = window_of(this);
    // winit's own answer when there is no window to raise, when it is already key, and when it could
    // never become key (a borderless or non-activating one): raising it would do nothing, and
    // dropping its context-clicks would leave it without any
    let key = window.is_none_or(|w| key_window(w) || !can_become_key(w));
    let accept = ACCEPT.load(Ordering::Relaxed) || window.is_some_and(palette);
    match decide(kind, accept, key, &SWALLOWING) {
        Action::Swallow => {}
        Action::Raise => {
            if let Some(w) = window {
                raise(w);
            }
        }
        Action::Pass => {
            // never 0 once wrapped (`wrap` refuses a method with no implementation)
            let old = original.load(Ordering::Relaxed);
            if old != 0 {
                // SAFETY: `old` is the implementation `class_replaceMethod` returned for this very
                // selector, so it has the signature of `Handler`.
                let old = unsafe { std::mem::transmute::<usize, Handler>(old) };
                old(this, sel, event);
            }
        }
    }
}

fn window_of(view: *mut AnyObject) -> Option<*mut AnyObject> {
    if view.is_null() {
        return None;
    }
    // SAFETY: AppKit calls the method on a live view, which answers `window` with a window or nil.
    let window: *mut AnyObject = unsafe { msg_send![view, window] };
    (!window.is_null()).then_some(window)
}

fn key_window(window: *mut AnyObject) -> bool {
    // SAFETY: `window` is the live window a view just answered; `isKeyWindow` takes nothing.
    let key: Bool = unsafe { msg_send![window, isKeyWindow] };
    key.as_bool()
}

/// A window that floats above the app's plain ones. Such a palette leaves the keyboard with the window
/// it belongs to, so every click in it is a background click: one that only brought it forward would
/// make it useless.
fn palette(window: *mut AnyObject) -> bool {
    // SAFETY: `window` is the live window a view just answered; `level` takes nothing and answers an
    // `NSInteger`.
    let level: isize = unsafe { msg_send![window, level] };
    level > 0
}

fn can_become_key(window: *mut AnyObject) -> bool {
    // SAFETY: `window` is the live window a view just answered; `canBecomeKeyWindow` takes nothing.
    let can: Bool = unsafe { msg_send![window, canBecomeKeyWindow] };
    can.as_bool()
}

/// Brings the app and `window` forward, as a click on a background window does.
fn raise(window: *mut AnyObject) {
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: the shared application takes this message (deprecated since macOS 14, which
        // still answers it, and the `activate` that replaces it is absent before 14).
        let _: () = unsafe { msg_send![&*app, activateIgnoringOtherApps: Bool::YES] };
    }
    // SAFETY: `window` is live; `makeKeyAndOrderFront:` takes a sender, which may be nil.
    let _: () = unsafe { msg_send![window, makeKeyAndOrderFront: std::ptr::null_mut::<AnyObject>()] };
}
