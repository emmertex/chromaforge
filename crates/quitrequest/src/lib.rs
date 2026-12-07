//! Quit requests the operating system makes of the app: on macOS Dock ▸ Quit, Quit in Activity Monitor,
//! logout and shutdown.
//!
//! Cmd-Q is the app's own menu item and runs the quit questions. These requests don't: AppKit asks the
//! application delegate's `applicationShouldTerminate:`, and winit 0.30's delegate has no such method, so AppKit
//! terminates the process with no prompt and no exit save. [`install`] adds the method to the delegate's class when
//! the app is about to finish launching (as `crates/opendocs` does for `application:openURLs:`). It answers
//! "terminate later" (`NSTerminateLater`), queues the request and calls the waker ([`set_waker`]); the app collects
//! it with [`take`], runs the same questions as Cmd-Q, and must then answer AppKit with [`reply`]: `true` to
//! terminate, `false` when the user cancelled, so a logout or shutdown that asked isn't left waiting.
//!
//! Sources: Apple's AppKit documentation (`applicationShouldTerminate:`, `NSTerminateLater`,
//! `replyToApplicationShouldTerminate:`) and Objective-C runtime documentation (`class_addMethod`).
//!
//! Adding a method to another crate's Objective-C class has no safe API: this is one of the crates allowed
//! `unsafe` (AGENTS.md), here inside `macos`. Its API is safe, and elsewhere [`install`] does nothing, [`take`] stays
//! `false` and [`reply`] does nothing.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// A request arrived and hasn't been taken yet.
static PENDING: AtomicBool = AtomicBool::new(false);
/// Called when a request arrives (unset until the window exists; the app takes it on its first frame).
static WAKER: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Receive the system's quit requests from now on. Call once, before the event loop runs. Does nothing except on
/// macOS.
pub fn install() {
    #[cfg(target_os = "macos")]
    macos::install();
}

/// Call `wake` whenever a request arrives, e.g. to repaint the window that takes it. Only the first waker set is
/// kept.
pub fn set_waker(wake: impl Fn() + Send + Sync + 'static) {
    let _ = WAKER.set(Box::new(wake));
}

/// Whether a request arrived since the last call. Requests that arrive before the window exists wait here.
pub fn take() -> bool {
    PENDING.swap(false, Ordering::SeqCst)
}

/// Answer the system's request: `true` lets it end the app, `false` tells it the app stays (the user cancelled).
/// Every request taken is owed an answer; requests that overlap share one. Call on the main thread; elsewhere, or off
/// it, nothing happens.
pub fn reply(terminate: bool) {
    #[cfg(target_os = "macos")]
    macos::reply(terminate);
    #[cfg(not(target_os = "macos"))]
    let _ = terminate;
}

/// Queue a request and wake the app (called by the macOS handler; elsewhere only by the tests).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn arrived() {
    PENDING.store(true, Ordering::SeqCst);
    if let Some(wake) = WAKER.get() {
        wake();
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::sel;
    use objc2_app_kit::{NSApplication, NSApplicationWillFinishLaunchingNotification};
    use objc2_foundation::{NSNotification, NSNotificationCenter, NSUInteger};

    /// `NSTerminateLater`: the app answers later, with `replyToApplicationShouldTerminate:`.
    const TERMINATE_LATER: NSUInteger = 2;

    /// The handler's signature, as the Objective-C runtime calls it.
    type ShouldTerminate = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> NSUInteger;

    pub fn install() {
        let block = RcBlock::new(|_: NonNull<NSNotification>| add_to_delegate());
        // SAFETY: the name is AppKit's notification constant; no object or queue filter, so the
        // block runs on the posting thread (AppKit posts it on the main thread). The notification
        // center keeps the registration (and the block) for the life of the app; the returned
        // observer token is only needed to unregister, which we never do.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillFinishLaunchingNotification),
                None,
                None,
                &block,
            );
        }
    }

    pub fn reply(terminate: bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            log::warn!("quit request answered off the main thread: ignored");
            return;
        };
        NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(terminate);
    }

    /// `applicationShouldTerminate:` on the application delegate's class (winit's).
    fn add_to_delegate() {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else {
            log::warn!("no application delegate: quitting from the Dock or at logout won't ask first");
            return;
        };
        if !add_should_terminate(AsRef::<AnyObject>::as_ref(&*delegate).class()) {
            log::warn!("the application delegate already decides whether the app terminates");
        }
    }

    /// Add [`should_terminate`] to `class` as `applicationShouldTerminate:`. False when the class already has that
    /// method, its own or a superclass's (it is then left as it is: `class_addMethod` would override an inherited one).
    pub(crate) fn add_should_terminate(class: &AnyClass) -> bool {
        if class.responds_to(sel!(applicationShouldTerminate:)) {
            return false;
        }
        let handler: ShouldTerminate = should_terminate;
        // SAFETY: `Imp` is the untyped form of a method implementation; the Objective-C runtime
        // calls it with the arguments the type encoding declares, which match `should_terminate`:
        // an `NSUInteger` return (`Q` on the 64-bit targets we build for), the receiver (`@`), the
        // selector (`:`) and the application (`@`). `class_addMethod` copies the encoding string
        // and never replaces an existing method; the class is a registered class, alive for the
        // life of the process.
        let added = unsafe {
            let imp = std::mem::transmute::<ShouldTerminate, Imp>(handler);
            objc2::ffi::class_addMethod(std::ptr::from_ref(class).cast_mut(), sel!(applicationShouldTerminate:), imp, c"Q@:@".as_ptr())
        };
        added.as_bool()
    }

    /// Queue the request and say the app will answer later. Never panics: it runs inside AppKit.
    pub(crate) extern "C-unwind" fn should_terminate(_delegate: &AnyObject, _cmd: Sel, _app: &AnyObject) -> NSUInteger {
        super::arrived();
        TERMINATE_LATER
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// The queue is global: tests that fill it take turns.
    static QUEUE: Mutex<()> = Mutex::new(());
    static WOKEN: AtomicUsize = AtomicUsize::new(0);

    fn turn() -> std::sync::MutexGuard<'static, ()> {
        let guard = QUEUE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = take();
        guard
    }

    #[test]
    fn a_request_waits_until_taken_and_wakes_the_app() {
        let _turn = turn();
        set_waker(|| {
            WOKEN.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!take(), "nothing asked");
        let before = WOKEN.load(Ordering::SeqCst);
        arrived();
        assert_eq!(WOKEN.load(Ordering::SeqCst), before + 1);
        assert!(take());
        assert!(!take(), "a request is taken once");
    }

    #[test]
    fn requests_before_the_window_exists_are_kept_for_its_first_frame() {
        let _turn = turn();
        arrived();
        arrived();
        assert!(take(), "two requests are one");
        assert!(!take());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn elsewhere_nothing_is_installed_and_replies_do_nothing() {
        let _turn = turn();
        install();
        reply(true);
        reply(false);
        assert!(!take());
    }

    /// The method `install` adds, called the way AppKit calls it: the request is queued and the answer is
    /// "terminate later"; a class that already has the method keeps its own.
    #[cfg(target_os = "macos")]
    #[test]
    #[allow(unsafe_code)]
    fn a_should_terminate_message_queues_the_request_and_says_later() {
        use objc2::rc::Retained;
        use objc2::runtime::{AnyObject, ClassBuilder, NSObject};
        use objc2::{ClassType, msg_send, sel};
        use objc2_foundation::NSUInteger;

        let _turn = turn();
        let class = ClassBuilder::new(c"QuitRequestTestDelegate", NSObject::class()).unwrap().register();
        assert!(!class.responds_to(sel!(applicationShouldTerminate:)));
        assert!(macos::add_should_terminate(class));
        assert!(!macos::add_should_terminate(class), "a second add leaves the method alone");

        // SAFETY: `class` is an NSObject subclass (`new` returns a retained instance), and it now
        // has `applicationShouldTerminate:` with the signature the message is sent with.
        let delegate: Retained<AnyObject> = unsafe { msg_send![class, new] };
        let app = NSObject::new();
        // SAFETY: as above: the delegate has the method, which takes the application and returns an `NSUInteger`.
        let answer: NSUInteger = unsafe { msg_send![&*delegate, applicationShouldTerminate: &*app] };
        assert_eq!(answer, 2, "NSTerminateLater: the app answers when the user has");
        assert!(take());
    }
}
