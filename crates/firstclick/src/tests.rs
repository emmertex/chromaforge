use super::*;

#[cfg(not(target_os = "macos"))]
#[test]
fn the_choice_is_unsupported_off_macos() {
    assert_eq!(set_accept_background_clicks(false), Err(Error::Unsupported));
    assert_eq!(set_accept_background_clicks(true), Err(Error::Unsupported));
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
    use objc2::{msg_send, sel};

    use std::sync::atomic::Ordering;

    use super::*;
    use crate::mac::{self, ACCEPT, REPLACED};

    extern "C-unwind" fn always_yes(_this: &AnyObject, _sel: Sel, _event: *mut AnyObject) -> Bool {
        Bool::YES
    }

    fn view_classes() -> (&'static AnyClass, &'static AnyClass) {
        let object = AnyClass::get(c"NSObject").unwrap();
        let mut view = ClassBuilder::new(c"FirstClickTestView", object).unwrap();
        // SAFETY: each function's signature matches its selector's.
        unsafe {
            view.add_method(sel!(acceptsFirstMouse:), always_yes as extern "C-unwind" fn(_, _, _) -> _);
            view.add_method(sel!(window), the_window as extern "C-unwind" fn(_, _) -> _);
        }
        let view = view.register();
        let child = ClassBuilder::new(c"FirstClickTestChild", view).unwrap().register();
        (view, child)
    }

    fn answer(class: &AnyClass) -> bool {
        // SAFETY: `new` returns an NSObject subclass instance; `acceptsFirstMouse:` takes nullable event.
        unsafe {
            let obj: Retained<AnyObject> = msg_send![class, new];
            msg_send![&*obj, acceptsFirstMouse: std::ptr::null_mut::<AnyObject>()]
        }
    }

    #[test]
    fn the_replaced_method_answers_from_the_choice() {
        let _only = CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(ACCEPT.load(Ordering::Relaxed), "background clicks are accepted by default");
        assert_eq!(set_accept_background_clicks(true), Ok(()), "keeping the default replaces nothing, on any thread");
        assert!(!REPLACED.load(Ordering::Relaxed));

        let off = std::thread::spawn(|| set_accept_background_clicks(false)).join().unwrap();
        assert_eq!(off, Err(Error::NotMainThread));
        assert!(ACCEPT.load(Ordering::Relaxed), "a refused call leaves the choice as it was");

        let (view, child) = view_classes();
        assert!(std::ptr::eq(mac::named_in(child, c"FirstClickTestView").unwrap(), view));
        assert!(mac::named_in(AnyClass::get(c"NSObject").unwrap(), c"FirstClickTestView").is_none());
        assert!(matches!(mac::replace_on(child), Err(Error::NoMethod(c)) if c == "FirstClickTestChild"));
        ACCEPT.store(false, Ordering::Relaxed);
        assert!(answer(view), "a refused subclass leaves its superclass's method alone");

        mac::replace_on(view).unwrap();
        assert!(!answer(view), "turned off, the click only brings the window forward");
        let window = window_class(c"FirstClickTestWindow");
        // SAFETY: a plain instance of a registered NSObject subclass, kept alive while the view answers it.
        let window: Retained<AnyObject> = unsafe { msg_send![window, new] };
        WINDOW.store(Retained::as_ptr(&window) as usize, Ordering::Relaxed);
        assert!(!answer(view), "the same in a plain window");
        LEVEL.store(3, Ordering::Relaxed);
        assert!(answer(view), "a palette takes the click whatever the choice");
        LEVEL.store(0, Ordering::Relaxed);
        WINDOW.store(0, Ordering::Relaxed);
        assert!(!answer(child), "a subclass follows its superclass");
        ACCEPT.store(true, Ordering::Relaxed);
        assert!(answer(view), "turned back on, the click acts again, with no relaunch");
        mac::replace_on(view).unwrap();
        assert!(answer(view), "replacing again changes nothing");
    }

    use std::sync::atomic::AtomicBool;

    use crate::mac::{Action, Right, decide};

    #[test]
    fn a_context_click_that_only_raises_the_window_is_dropped_whole() {
        let swallowing = AtomicBool::new(false);
        // background click choice off, window not key: raised, and the rest of the click is dropped
        assert_eq!(decide(Right::Down, false, false, &swallowing), Action::Raise);
        assert_eq!(decide(Right::Drag, false, true, &swallowing), Action::Swallow);
        assert_eq!(decide(Right::Up, false, true, &swallowing), Action::Swallow);
        // the next click in the now-key window acts as usual
        assert_eq!(decide(Right::Down, false, true, &swallowing), Action::Pass);
        assert_eq!(decide(Right::Drag, false, true, &swallowing), Action::Pass);
        assert_eq!(decide(Right::Up, false, true, &swallowing), Action::Pass);
        // a release with no raising press before it is passed on
        assert_eq!(decide(Right::Up, false, false, &swallowing), Action::Pass);
        // with the choice on nothing is held back, key window or not
        assert_eq!(decide(Right::Down, true, false, &swallowing), Action::Pass);
        assert_eq!(decide(Right::Up, true, false, &swallowing), Action::Pass);
    }

    static CALLS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

    extern "C-unwind" fn saw_down(_this: &AnyObject, _sel: Sel, _event: *mut AnyObject) {
        CALLS.lock().unwrap().push("down");
    }
    extern "C-unwind" fn saw_drag(_this: &AnyObject, _sel: Sel, _event: *mut AnyObject) {
        CALLS.lock().unwrap().push("drag");
    }
    extern "C-unwind" fn saw_up(_this: &AnyObject, _sel: Sel, _event: *mut AnyObject) {
        CALLS.lock().unwrap().push("up");
    }

    /// The window the test view answers with (0: none), and what it says about itself.
    static WINDOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static KEY: AtomicBool = AtomicBool::new(false);
    static CAN_BE_KEY: AtomicBool = AtomicBool::new(true);
    static LEVEL: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    /// Serialises the tests that change the process-wide choice or the view's window.
    static CHOICE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    extern "C-unwind" fn the_window(_this: &AnyObject, _sel: Sel) -> *mut AnyObject {
        WINDOW.load(Ordering::Relaxed) as *mut AnyObject
    }
    extern "C-unwind" fn is_key(_this: &AnyObject, _sel: Sel) -> Bool {
        Bool::new(KEY.load(Ordering::Relaxed))
    }
    extern "C-unwind" fn can_be_key(_this: &AnyObject, _sel: Sel) -> Bool {
        Bool::new(CAN_BE_KEY.load(Ordering::Relaxed))
    }
    extern "C-unwind" fn raised(_this: &AnyObject, _sel: Sel, _sender: *mut AnyObject) {
        CALLS.lock().unwrap().push("raise");
    }

    extern "C-unwind" fn level(_this: &AnyObject, _sel: Sel) -> isize {
        LEVEL.load(Ordering::Relaxed)
    }

    fn window_class(name: &std::ffi::CStr) -> &'static AnyClass {
        let mut win = ClassBuilder::new(name, AnyClass::get(c"NSObject").unwrap()).unwrap();
        // SAFETY: each function's signature matches its selector's.
        unsafe {
            win.add_method(sel!(isKeyWindow), is_key as extern "C-unwind" fn(_, _) -> _);
            win.add_method(sel!(canBecomeKeyWindow), can_be_key as extern "C-unwind" fn(_, _) -> _);
            win.add_method(sel!(makeKeyAndOrderFront:), raised as extern "C-unwind" fn(_, _, _));
            win.add_method(sel!(level), level as extern "C-unwind" fn(_, _) -> _);
        }
        win.register()
    }

    #[test]
    fn the_wrapped_right_button_methods_still_reach_the_views_own() {
        let _only = CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let object = AnyClass::get(c"NSObject").unwrap();
        let mut view = ClassBuilder::new(c"FirstClickRightView", object).unwrap();
        // SAFETY: each function's signature matches its selector's (one object argument, no result).
        unsafe {
            view.add_method(sel!(rightMouseDown:), saw_down as extern "C-unwind" fn(_, _, _));
            view.add_method(sel!(rightMouseDragged:), saw_drag as extern "C-unwind" fn(_, _, _));
            view.add_method(sel!(rightMouseUp:), saw_up as extern "C-unwind" fn(_, _, _));
            // a view is asked for its window: none at first, as for one not yet on screen
            view.add_method(sel!(window), the_window as extern "C-unwind" fn(_, _) -> _);
        }
        let view = view.register();
        let win = window_class(c"FirstClickRightWindow");
        let bare = ClassBuilder::new(c"FirstClickBareView", object).unwrap().register();
        assert!(matches!(mac::wrap_context_clicks(bare), Err(Error::NoMethod(_))), "a view without them is an error");

        mac::wrap_context_clicks(view).unwrap();
        mac::wrap_context_clicks(view).unwrap(); // again: nothing changes, no wrap of a wrap

        // SAFETY: a plain instance of a registered NSObject subclass; each method takes a nullable event.
        let obj: Retained<AnyObject> = unsafe { msg_send![view, new] };
        unsafe {
            let none = std::ptr::null_mut::<AnyObject>();
            let _: () = msg_send![&*obj, rightMouseDown: none];
            let _: () = msg_send![&*obj, rightMouseDragged: none];
            let _: () = msg_send![&*obj, rightMouseUp: none];
        }
        let calls = || std::mem::take(&mut *CALLS.lock().unwrap());
        assert_eq!(calls(), ["down", "drag", "up"], "a view with no window passes every event, once");

        // SAFETY: a plain instance of a registered NSObject subclass, kept alive for the test.
        let window: Retained<AnyObject> = unsafe { msg_send![win, new] };
        WINDOW.store(Retained::as_ptr(&window) as usize, Ordering::Relaxed);
        let click = || unsafe {
            let none = std::ptr::null_mut::<AnyObject>();
            let _: () = msg_send![&*obj, rightMouseDown: none];
            let _: () = msg_send![&*obj, rightMouseDragged: none];
            let _: () = msg_send![&*obj, rightMouseUp: none];
        };

        ACCEPT.store(true, Ordering::Relaxed);
        KEY.store(false, Ordering::Relaxed);
        click();
        assert_eq!(calls(), ["down", "drag", "up"], "with background clicks on, a background window's click is passed on");

        ACCEPT.store(false, Ordering::Relaxed);
        click();
        assert_eq!(calls(), ["raise"], "turned off, a background window is raised and the whole click is dropped");
        LEVEL.store(3, Ordering::Relaxed);
        click();
        assert_eq!(calls(), ["down", "drag", "up"], "a palette gets its context-clicks without being raised");
        LEVEL.store(0, Ordering::Relaxed);
        KEY.store(true, Ordering::Relaxed);
        click();
        assert_eq!(calls(), ["down", "drag", "up"], "the window now in front gets its context-clicks");

        KEY.store(false, Ordering::Relaxed);
        CAN_BE_KEY.store(false, Ordering::Relaxed);
        click();
        assert_eq!(calls(), ["down", "drag", "up"], "a window that can never be key keeps its context-clicks");

        ACCEPT.store(true, Ordering::Relaxed);
        WINDOW.store(0, Ordering::Relaxed);
    }
}
